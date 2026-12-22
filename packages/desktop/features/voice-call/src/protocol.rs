//! JSON lines between the app and the voice program. The other side of this contract is
//! `packages/voice/src/protocol.rs`; a change there raises [`VERSION`] in both.

use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum In {
    Start(Start),
    /// Clears what a call that crashed left in its session.
    Forget(Start),
    /// Fetches the voice models. Sent only after the user agreed to the download.
    Download,
    /// Deletes them again.
    Remove,
    Mute {
        on: bool,
    },
    /// Stops the voice, not the work.
    Quiet,
    Hangup,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Start {
    pub server: Server,
    pub session: String,
}

#[derive(Clone, Serialize, PartialEq)]
pub struct Server {
    pub base: String,
    /// The whole Authorization header. It travels on stdin so that it never shows in a process
    /// list.
    pub auth: Option<String>,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server").field("base", &self.base).field("auth", &self.auth.as_ref().map(|_| "…")).finish()
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Connecting,
    Listening,
    Thinking,
    Speaking,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Who {
    User,
    Agent,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Out {
    Hello { version: u32 },
    State { phase: Phase, muted: bool },
    /// `id` stays the same while a caption grows; an empty text takes it back.
    Caption { id: u64, who: Who, text: Box<str> },
    /// Microphone level, 0 to 1.
    Level { value: f32 },
    /// The session waits for the user's choice on the screen.
    NeedsDecision { waiting: bool },
    Notice { text: Box<str> },
    NeedsModels { bytes: u64 },
    Download { done: u64, total: u64 },
    Downloaded,
    Removed,
    Error { message: Box<str> },
    Ended,
}
